// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// RpgIslands.tsx
import { useState as useState3 } from "skin://sdk/react.js";
import { useWorld as useWorld4 } from "skin://sdk/index.js";

// IslandBar.tsx
import { useWorld as useWorld2 } from "skin://sdk/index.js";

// QuickActions.tsx
import { useDrawer } from "skin://sdk/index.js";

// drawer-requests.ts
function contextMountsRequest(projectId) {
  return { kind: "context_manager", projectId: projectId ?? "proj_default" };
}
function entityDrawerRequest(entity, projectId, leadBotId) {
  switch (entity.kind) {
    case "command_tent":
      return { kind: "bot_chat", botId: leadBotId, projectId };
    case "hero":
      return entity.botId ? { kind: "bot_chat", botId: entity.botId, projectId } : null;
    case "quest_board":
      return { kind: "workflow_launcher", projectId };
    case "portal":
      return contextMountsRequest(projectId);
    case "monster":
    case "watchtower":
    case "minion":
      return entity.sessionId ? { kind: "session_inspector", sessionId: entity.sessionId } : null;
  }
}

// useLeadBotId.ts
import { useWorld } from "skin://sdk/index.js";
function useLeadBotId(projectId) {
  return useWorld().getBots(projectId).at(0)?.id ?? "bot_main";
}

// QuickActions.tsx
import { jsx } from "skin://sdk/jsx-runtime.js";
function QuickActions({ projectId }) {
  const drawer = useDrawer();
  const leadBotId = useLeadBotId(projectId);
  const actions = [
    {
      label: "Quest Board",
      meaning: "Workflows",
      action: "open-quest-board",
      request: { kind: "workflow_launcher", projectId }
    },
    {
      label: "Portals",
      meaning: "Project context mounts",
      action: "open-portals",
      request: contextMountsRequest(projectId)
    },
    {
      label: "Hero Sheet",
      meaning: "Edit Bot",
      action: "open-hero-editor",
      request: { kind: "bot_editor", botId: leadBotId }
    },
    {
      label: "Packages",
      meaning: "Packages and skins",
      action: "open-packages",
      request: { kind: "package_manager" }
    }
  ];
  return /* @__PURE__ */ jsx("div", { className: "rpg-quick-actions", children: actions.map(({ label, meaning, action, request }) => /* @__PURE__ */ jsx(
    "button",
    {
      type: "button",
      className: "rpg-btn",
      "data-action": action,
      title: meaning,
      "aria-label": `${label}: ${meaning}`,
      onClick: () => drawer.open(request),
      children: label
    },
    action
  )) });
}

// IslandBar.tsx
import { jsx as jsx2, jsxs } from "skin://sdk/jsx-runtime.js";
function IslandBar({ projectId, onSelectProject }) {
  const world = useWorld2();
  return /* @__PURE__ */ jsxs("header", { className: "rpg-island-bar", children: [
    /* @__PURE__ */ jsx2("div", { className: "rpg-islands-tabs", role: "group", "aria-label": "Projects", children: world.getProjects().map((project) => {
      const active = project.id === projectId;
      return /* @__PURE__ */ jsx2(
        "button",
        {
          type: "button",
          className: "rpg-btn",
          "data-island-project-id": project.id,
          "data-active": active,
          title: `Project: ${project.name}`,
          "aria-pressed": active,
          onClick: () => onSelectProject(project.id),
          children: `\u{1F3DD} ${project.name}`
        },
        project.id
      );
    }) }),
    /* @__PURE__ */ jsx2(QuickActions, { projectId })
  ] });
}

// WorldStage.tsx
import { useMemo, useRef as useRef2, useState as useState2 } from "skin://sdk/react.js";
import {
  useDrawer as useDrawer2,
  usePrefersReducedMotion,
  useWorld as useWorld3
} from "skin://sdk/index.js";

// useMapKeyboard.ts
import { useState } from "skin://sdk/react.js";
function describe(entity) {
  return entity.intentTooltip ? `${entity.label}: ${entity.intentTooltip}` : entity.label;
}
function useMapKeyboard(engineRef, onActivate) {
  const [announcement, setAnnouncement] = useState("");
  const moveFocus = (engine, step) => {
    const entities = engine.getLayout().entities;
    if (entities.length === 0) {
      setAnnouncement("Nothing on this island yet.");
      return;
    }
    const current = engine.getFocusedEntity();
    const idx = current ? entities.findIndex((e) => e.id === current.id) : -1;
    const next = idx < 0 ? step > 0 ? 0 : entities.length - 1 : (idx + step + entities.length) % entities.length;
    const entity = entities[next];
    engine.setFocusedEntity(entity.id);
    setAnnouncement(`${describe(entity)} (${next + 1} of ${entities.length})`);
  };
  const onKeyDown = (ev) => {
    const engine = engineRef.current;
    if (!engine) return;
    switch (ev.key) {
      case "ArrowRight":
      case "ArrowDown":
        ev.preventDefault();
        moveFocus(engine, 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        ev.preventDefault();
        moveFocus(engine, -1);
        break;
      case "Home":
        ev.preventDefault();
        engine.setFocusedEntity(null);
        moveFocus(engine, 1);
        break;
      case "Enter":
      case " ": {
        const entity = engine.getFocusedEntity();
        if (entity) {
          ev.preventDefault();
          onActivate(entity);
        }
        break;
      }
      case "Escape":
        if (engine.getFocusedEntity()) {
          engine.setFocusedEntity(null);
          setAnnouncement("");
        }
        break;
    }
  };
  return { announcement, onKeyDown };
}

// useWorldCanvas.ts
import { useEffect, useRef } from "skin://sdk/react.js";

// world-canvas.ts
var WORLD_WIDTH = 1280;
var WORLD_HEIGHT = 760;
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
function computeWorldLayout(snapshot, selectedProjectId, mounts = [], width = WORLD_WIDTH, height = WORLD_HEIGHT) {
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
var EMPTY_LAYOUT = {
  width: WORLD_WIDTH,
  height: WORLD_HEIGHT,
  entities: [],
  projectiles: []
};
var RpgWorldCanvas = class {
  constructor(canvas, initialLayout = EMPTY_LAYOUT) {
    this.panX = 0;
    this.panY = 0;
    this.zoom = 1;
    this.phase = 0;
    this.targetFps = 60;
    this.rafId = null;
    this.paused = false;
    /** `prefers-reduced-motion`: draw still frames only (review-3 U22). */
    this.reducedMotion = false;
    /** Entity chosen with the keyboard; drawn with a focus ring. */
    this.focusedId = null;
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

// useWorldCanvas.ts
function useWorldCanvas(canvasRef, { layout, targetFps, reducedMotion }) {
  const engineRef = useRef(null);
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const engine = new RpgWorldCanvas(canvas);
    engineRef.current = engine;
    engine.start();
    return () => {
      engine.stop();
      engineRef.current = null;
    };
  }, [canvasRef]);
  useEffect(() => {
    engineRef.current?.setLayout(layout);
  }, [layout]);
  useEffect(() => {
    engineRef.current?.setTargetFps(targetFps);
  }, [targetFps]);
  useEffect(() => {
    engineRef.current?.setReducedMotion(reducedMotion);
  }, [reducedMotion]);
  return engineRef;
}

// WorldStage.tsx
import { jsx as jsx3, jsxs as jsxs2 } from "skin://sdk/jsx-runtime.js";
function locate(ev) {
  const canvas = ev.currentTarget;
  const rect = canvas.getBoundingClientRect();
  const left = ev.clientX - rect.left;
  const top = ev.clientY - rect.top;
  return {
    left,
    top,
    x: left * (rect.width > 0 ? canvas.width / rect.width : 1),
    y: top * (rect.height > 0 ? canvas.height / rect.height : 1)
  };
}
function WorldStage({ projectId, mounts }) {
  const world = useWorld3();
  const drawer = useDrawer2();
  const leadBotId = useLeadBotId(projectId);
  const reducedMotion = usePrefersReducedMotion();
  const targetFps = world.getPowerThrottle().target_fps;
  const worldVersion = world.getVersion();
  const layout = useMemo(
    () => computeWorldLayout(world.getSnapshot(), projectId, mounts),
    [world, worldVersion, projectId, mounts]
  );
  const canvasRef = useRef2(null);
  const engineRef = useWorldCanvas(canvasRef, { layout, targetFps, reducedMotion });
  const [tooltip, setTooltip] = useState2(null);
  const activate = (entity) => {
    const request = entityDrawerRequest(entity, projectId, leadBotId);
    if (request) drawer.open(request);
  };
  const keyboard = useMapKeyboard(engineRef, activate);
  const onClick = (ev) => {
    const { x, y } = locate(ev);
    const hit = engineRef.current?.hitTest(x, y);
    if (hit) activate(hit);
  };
  const onMouseMove = (ev) => {
    const { x, y, left, top } = locate(ev);
    const text = engineRef.current?.hitTest(x, y)?.intentTooltip;
    setTooltip(text ? { text, left: left + 12, top: top + 12 } : null);
  };
  return /* @__PURE__ */ jsxs2(
    "main",
    {
      className: "rpg-stage",
      "data-animation": reducedMotion || targetFps <= 0 ? "paused" : "running",
      children: [
        /* @__PURE__ */ jsx3(
          "canvas",
          {
            ref: canvasRef,
            className: "rpg-canvas",
            width: WORLD_WIDTH,
            height: WORLD_HEIGHT,
            tabIndex: 0,
            role: "application",
            "aria-roledescription": "world map",
            "aria-label": "Project world. Arrow keys move between places and Bots, Enter or Space opens the selected one, Escape clears the selection.",
            onClick,
            onMouseMove,
            onKeyDown: keyboard.onKeyDown
          }
        ),
        /* @__PURE__ */ jsx3(
          "div",
          {
            className: "rpg-tooltip",
            "data-testid": "rpg-tooltip",
            style: tooltip ? { display: "block", left: tooltip.left, top: tooltip.top } : void 0,
            children: tooltip?.text
          }
        ),
        /* @__PURE__ */ jsx3("div", { className: "rpg-sr-only", "aria-live": "polite", "data-testid": "rpg-live", children: keyboard.announcement })
      ]
    }
  );
}

// RpgIslands.tsx
import { jsx as jsx4, jsxs as jsxs3 } from "skin://sdk/jsx-runtime.js";
function RpgIslands({ mountsByProject }) {
  const world = useWorld4();
  const [pickedProjectId, setPickedProjectId] = useState3();
  const projectId = pickedProjectId ?? world.getProjects().at(0)?.id;
  return /* @__PURE__ */ jsxs3("div", { className: "rpg-shell", children: [
    /* @__PURE__ */ jsx4(IslandBar, { projectId, onSelectProject: setPickedProjectId }),
    /* @__PURE__ */ jsx4(
      WorldStage,
      {
        projectId,
        mounts: projectId ? mountsByProject?.[projectId] : void 0
      }
    )
  ] });
}

// skin.tsx
import { jsx as jsx5 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx5(RpgIslands, {}));
