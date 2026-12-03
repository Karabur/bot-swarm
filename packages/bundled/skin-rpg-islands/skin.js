// packages/bundled/skin-rpg-islands/skin.ts
import {
  BsDrawerHost,
  createSkinSdk
} from "skin://sdk/index.js";

// packages/bundled/skin-rpg-islands/world-canvas.ts
function activityToHeroPose(activity) {
  switch (activity) {
    case "reading":
      return "scroll";
    case "editing":
      return "forge";
    case "running_cli":
    case "testing":
      return "sword";
    case "committing":
      return "chest";
    default:
      return "campfire";
  }
}
function isSubagentActive(sub) {
  return sub.state === "queued" || sub.state === "thinking" || sub.state === "acting" || sub.state === "waiting_input";
}
function computeWorldLayout(snapshot, selectedProjectId, mounts = [], width = 1280, height = 760) {
  const activeProjectId = selectedProjectId ?? snapshot.projects[0]?.id ?? void 0;
  const entities = [];
  const centerMap = /* @__PURE__ */ new Map();
  const tent = {
    id: "command_tent",
    kind: "command_tent",
    label: "Command Tent",
    x: 240,
    y: 350,
    radius: 38,
    scale: 1,
    intentTooltip: "Open Command Tent Chat",
    projectId: activeProjectId,
    color: "#f59e0b"
  };
  entities.push(tent);
  centerMap.set(tent.id, { x: tent.x, y: tent.y });
  const questBoard = {
    id: "quest_board",
    kind: "quest_board",
    label: "Quest Board",
    x: 240,
    y: 520,
    radius: 30,
    scale: 1,
    intentTooltip: "Launch Workflow or Plugin Quest",
    projectId: activeProjectId,
    color: "#eab308"
  };
  entities.push(questBoard);
  centerMap.set(questBoard.id, { x: questBoard.x, y: questBoard.y });
  const externalMounts = mounts.filter((m) => m.kind !== "local_dir");
  externalMounts.forEach((mount, idx) => {
    const label = mount.kind === "ssh_dir" ? `SSH:${mount.host}` : mount.kind === "google_drive" ? `GDrive:${mount.folder_id.slice(0, 8)}` : mount.kind === "linear" ? `Linear:${mount.team}` : `Plugin:${mount.connector_id}`;
    const px = 420 + idx * 130;
    const py = 140;
    const portal = {
      id: `portal_${idx}`,
      kind: "portal",
      label,
      x: px,
      y: py,
      radius: 26,
      scale: 1,
      mountKind: mount.kind,
      intentTooltip: `Mystic Portal (${label})`,
      projectId: activeProjectId,
      color: "#8b5cf6"
    };
    entities.push(portal);
    centerMap.set(portal.id, { x: px, y: py });
  });
  const bots = snapshot.bots.filter(
    (b) => !activeProjectId || !b.project_id || b.project_id === activeProjectId
  );
  bots.forEach((bot, idx) => {
    const hx = 370 + idx % 3 * 105;
    const hy = 310 + Math.floor(idx / 3) * 110;
    const pose = activityToHeroPose(bot.activity);
    const hero = {
      id: bot.id,
      kind: "hero",
      label: bot.name,
      x: hx,
      y: hy,
      radius: 24,
      scale: 1,
      pose,
      botId: bot.id,
      projectId: activeProjectId,
      intentTooltip: `${bot.name} (${bot.state}) \xB7 ${bot.activity} [${pose}]`,
      color: bot.state === "error" || bot.state === "needs_input" ? "#f87171" : bot.state === "working" ? "#38bdf8" : "#4ade80"
    };
    entities.push(hero);
    centerMap.set(bot.id, { x: hx, y: hy });
  });
  const bgSessions = snapshot.sessions.filter(
    (s) => s.kind !== "chat" && (!activeProjectId || !s.project_id || s.project_id === activeProjectId)
  );
  const tasks = bgSessions.filter((s) => s.kind === "task");
  const automations = bgSessions.filter((s) => s.kind === "automation");
  tasks.forEach((sess, idx) => {
    const mx = 790 + idx % 2 * 190;
    const my = 270 + Math.floor(idx / 2) * 145;
    const hp = Math.max(0, Math.min(1, 1 - (sess.progress ?? 0)));
    const scale = 0.85 + Math.min(5, Math.max(1, sess.complexity ?? 1)) * 0.16;
    const monster = {
      id: sess.id,
      kind: "monster",
      label: sess.title,
      x: mx,
      y: my,
      radius: Math.round(24 * scale),
      scale,
      hp,
      sessionId: sess.id,
      botId: sess.bot_id ?? void 0,
      projectId: activeProjectId,
      intentTooltip: `${sess.title} \xB7 HP ${Math.round(hp * 100)}% (${sess.state})`,
      color: sess.state === "completed" ? "#4ade80" : sess.state === "failed" ? "#991b1b" : "#ef4444"
    };
    entities.push(monster);
    centerMap.set(sess.id, { x: mx, y: my });
  });
  automations.forEach((sess, idx) => {
    const wx = 820 + idx * 140;
    const wy = 560;
    const tower = {
      id: sess.id,
      kind: "watchtower",
      label: sess.title,
      x: wx,
      y: wy,
      radius: 26,
      scale: 1,
      sessionId: sess.id,
      intentTooltip: `Watchtower: ${sess.title} (${sess.state})`,
      color: "#38bdf8"
    };
    entities.push(tower);
    centerMap.set(sess.id, { x: wx, y: wy });
  });
  const activeSubs = snapshot.subagents.filter(isSubagentActive);
  activeSubs.forEach((sub, idx) => {
    const anchor = centerMap.get(sub.session_id) ?? { x: 640, y: 360 };
    const angle = idx / Math.max(1, activeSubs.length) * Math.PI * 2;
    const sx = Math.round(anchor.x + Math.cos(angle) * 56);
    const sy = Math.round(anchor.y + Math.sin(angle) * 56);
    const minion = {
      id: sub.id,
      kind: "minion",
      label: sub.role,
      x: sx,
      y: sy,
      radius: 14,
      scale: 0.75,
      sessionId: sub.session_id,
      subagentId: sub.id,
      intentTooltip: `Minion ${sub.role} (${sub.activity})`,
      color: "#c084fc"
    };
    entities.push(minion);
    centerMap.set(sub.id, { x: sx, y: sy });
  });
  const projectiles = [];
  for (const flow of snapshot.recent_flows.slice(0, 12)) {
    const fromPos = centerMap.get(flow.from_id) ?? { x: tent.x, y: tent.y };
    const toPos = centerMap.get(flow.to_id) ?? { x: 790, y: 270 };
    projectiles.push({
      id: flow.id,
      fromX: fromPos.x,
      fromY: fromPos.y,
      toX: toPos.x,
      toY: toPos.y,
      summary: flow.summary,
      color: flow.kind === "task_callback" ? "#4ade80" : "#fbbf24"
    });
  }
  return { width, height, projectId: activeProjectId, entities, projectiles };
}
var RpgWorldCanvas = class {
  canvas;
  layout;
  panX = 0;
  panY = 0;
  zoom = 1;
  phase = 0;
  targetFps = 60;
  rafId = null;
  paused = false;
  /** `prefers-reduced-motion`: draw still frames only (review-3 U22). */
  reducedMotion = false;
  /** Entity chosen with the keyboard; drawn with a focus ring. */
  focusedId = null;
  constructor(canvas, initialLayout) {
    this.canvas = canvas;
    this.layout = initialLayout;
  }
  setLayout(layout) {
    this.layout = layout;
    this.draw();
  }
  getLayout() {
    return this.layout;
  }
  setPanZoom(panX, panY, zoom) {
    this.panX = panX;
    this.panY = panY;
    this.zoom = Math.max(0.4, Math.min(2.5, zoom));
    this.draw();
  }
  setTargetFps(fps) {
    this.targetFps = fps;
    if (fps <= 0) {
      this.paused = true;
      this.stop();
      this.draw();
    } else {
      this.paused = false;
      this.start();
    }
  }
  isPaused() {
    return this.paused;
  }
  /** Stops (or allows) animation for users who ask for less motion. */
  setReducedMotion(reduce) {
    this.reducedMotion = reduce;
    if (reduce) {
      this.stop();
      this.phase = 0;
      this.draw();
    } else if (this.targetFps > 0) {
      this.paused = false;
      this.start();
    }
  }
  isAnimating() {
    return this.rafId !== null;
  }
  /** Marks the keyboard-selected entity (`null` clears it). */
  setFocusedEntity(id) {
    this.focusedId = id;
    this.draw();
  }
  getFocusedEntity() {
    return this.layout.entities.find((e) => e.id === this.focusedId) ?? null;
  }
  hitTest(clientX, clientY) {
    const wx = (clientX - this.panX) / this.zoom;
    const wy = (clientY - this.panY) / this.zoom;
    for (let i = this.layout.entities.length - 1; i >= 0; i--) {
      const ent = this.layout.entities[i];
      const dx = wx - ent.x;
      const dy = wy - ent.y;
      if (dx * dx + dy * dy <= ent.radius * ent.radius) {
        return ent;
      }
    }
    return null;
  }
  start() {
    if (this.reducedMotion) {
      this.draw();
      return;
    }
    if (this.targetFps <= 0 || this.rafId !== null) return;
    if (typeof requestAnimationFrame !== "function") {
      this.draw();
      return;
    }
    let lastTs = 0;
    const loop = (ts) => {
      if (this.paused) return;
      const interval = 1e3 / Math.max(1, this.targetFps);
      if (ts - lastTs >= interval) {
        lastTs = ts;
        this.phase = (this.phase + 0.04) % (Math.PI * 2);
        this.draw();
      }
      this.rafId = requestAnimationFrame(loop);
    };
    this.rafId = requestAnimationFrame(loop);
  }
  stop() {
    if (this.rafId !== null && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
  }
  draw() {
    const ctx = this.canvas.getContext("2d");
    if (!ctx) return;
    const w = this.canvas.width || this.layout.width;
    const h = this.canvas.height || this.layout.height;
    ctx.clearRect(0, 0, w, h);
    ctx.save();
    ctx.translate(this.panX, this.panY);
    ctx.scale(this.zoom, this.zoom);
    ctx.fillStyle = "#166534";
    ctx.strokeStyle = "#d97706";
    ctx.lineWidth = 6;
    ctx.beginPath();
    ctx.roundRect(140, 90, 960, 560, 42);
    ctx.fill();
    ctx.stroke();
    for (const p of this.layout.projectiles) {
      ctx.strokeStyle = p.color;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(p.fromX, p.fromY);
      ctx.lineTo(p.toX, p.toY);
      ctx.stroke();
      const t = (Math.sin(this.phase) + 1) / 2;
      const px = p.fromX + (p.toX - p.fromX) * t;
      const py = p.fromY + (p.toY - p.fromY) * t;
      ctx.fillStyle = p.color;
      ctx.beginPath();
      ctx.arc(px, py, 5, 0, Math.PI * 2);
      ctx.fill();
    }
    for (const ent of this.layout.entities) {
      ctx.fillStyle = ent.color;
      ctx.beginPath();
      ctx.arc(ent.x, ent.y, ent.radius, 0, Math.PI * 2);
      ctx.fill();
      ctx.strokeStyle = "#fef3c7";
      ctx.lineWidth = 2;
      ctx.stroke();
      if (ent.kind === "monster" && typeof ent.hp === "number") {
        const bw = 54;
        const bx = ent.x - bw / 2;
        const by = ent.y - ent.radius - 12;
        ctx.fillStyle = "#111827";
        ctx.fillRect(bx, by, bw, 6);
        ctx.fillStyle = "#ef4444";
        ctx.fillRect(bx, by, Math.round(bw * ent.hp), 6);
      }
      if (ent.id === this.focusedId) {
        ctx.strokeStyle = "#38bdf8";
        ctx.lineWidth = 4;
        ctx.beginPath();
        ctx.arc(ent.x, ent.y, ent.radius + 7, 0, Math.PI * 2);
        ctx.stroke();
      }
      ctx.fillStyle = "#fef3c7";
      ctx.font = "bold 12px monospace";
      ctx.textAlign = "center";
      ctx.fillText(ent.label, ent.x, ent.y + ent.radius + 14);
    }
    ctx.restore();
  }
};

// packages/bundled/skin-rpg-islands/skin.ts
function mountRpgIslands(container, opts) {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;
  let activeProjectId = store.getProjects()[0]?.id;
  const mountsByProject = opts?.mountsByProject ?? {};
  const shell = document.createElement("div");
  shell.className = "rpg-shell";
  const bar = document.createElement("header");
  bar.className = "rpg-island-bar";
  const islandsTabs = document.createElement("div");
  islandsTabs.className = "rpg-islands-tabs";
  islandsTabs.setAttribute("role", "group");
  islandsTabs.setAttribute("aria-label", "Projects");
  const quickActions = document.createElement("div");
  quickActions.className = "rpg-quick-actions";
  const addQuickBtn = (label, meaning, action, fn) => {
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
  canvas.tabIndex = 0;
  canvas.setAttribute("role", "application");
  canvas.setAttribute("aria-roledescription", "world map");
  canvas.setAttribute(
    "aria-label",
    "Project world. Arrow keys move between places and Bots, Enter or Space opens the selected one, Escape clears the selection."
  );
  const liveRegion = document.createElement("div");
  liveRegion.className = "rpg-sr-only";
  liveRegion.setAttribute("aria-live", "polite");
  liveRegion.dataset.testid = "rpg-live";
  stage.append(canvas, tooltip, liveRegion);
  const drawerHost = drawer.host instanceof BsDrawerHost ? drawer.host : new BsDrawerHost();
  drawerHost.store = store;
  drawerHost.client = client;
  shell.append(bar, stage, drawerHost);
  container.replaceChildren(shell);
  const initialLayout = computeWorldLayout(
    store.getSnapshot(),
    activeProjectId,
    activeProjectId ? mountsByProject[activeProjectId] ?? [] : []
  );
  const worldCanvas = new RpgWorldCanvas(canvas, initialLayout);
  const activateEntity = (entity) => {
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
  const renderIslandTabs = () => {
    const projects = store.getProjects();
    if (!activeProjectId && projects.length > 0) {
      activeProjectId = projects[0].id;
    }
    const buttons = [];
    for (const proj of projects) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "rpg-btn";
      btn.dataset.islandProjectId = proj.id;
      btn.dataset.active = String(proj.id === activeProjectId);
      btn.textContent = `\u{1F3DD} ${proj.name}`;
      btn.title = `Project: ${proj.name}`;
      btn.setAttribute("aria-pressed", String(proj.id === activeProjectId));
      btn.addEventListener("click", () => {
        selectProject(proj.id);
      });
      buttons.push(btn);
    }
    islandsTabs.replaceChildren(...buttons);
  };
  const syncWorld = () => {
    renderIslandTabs();
    const mounts = activeProjectId ? mountsByProject[activeProjectId] ?? [] : [];
    const layout = computeWorldLayout(
      store.getSnapshot(),
      activeProjectId,
      mounts,
      canvas.width,
      canvas.height
    );
    worldCanvas.setLayout(layout);
    worldCanvas.setTargetFps(store.getPowerThrottle().target_fps);
  };
  const selectProject = (projectId) => {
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
  const describe = (entity) => entity.intentTooltip ? `${entity.label}: ${entity.intentTooltip}` : entity.label;
  const moveFocus = (step) => {
    const entities = worldCanvas.getLayout().entities;
    if (entities.length === 0) {
      liveRegion.textContent = "Nothing on this island yet.";
      return;
    }
    const current = worldCanvas.getFocusedEntity();
    const idx = current ? entities.findIndex((e) => e.id === current.id) : -1;
    const next = idx < 0 ? step > 0 ? 0 : entities.length - 1 : (idx + step + entities.length) % entities.length;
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
  const motionQuery = typeof window !== "undefined" && typeof window.matchMedia === "function" ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const onMotionChange = () => worldCanvas.setReducedMotion(Boolean(motionQuery?.matches));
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
    }
  };
}
if (typeof document !== "undefined") {
  const app = document.getElementById("app");
  if (app) {
    mountRpgIslands(app);
  }
}
export {
  mountRpgIslands
};
