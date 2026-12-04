// packages/bundled/skin-iron-hud/skin.ts
import {
  BsDrawerHost,
  createSkinSdk
} from "skin://sdk/index.js";
var HELMET_HIT_POLYGON = [
  [0.5, 0.05],
  [0.74, 0.13],
  [0.84, 0.35],
  [0.8, 0.6],
  [0.86, 0.68],
  [0.73, 0.87],
  [0.6, 0.95],
  [0.4, 0.95],
  [0.27, 0.87],
  [0.14, 0.68],
  [0.2, 0.6],
  [0.16, 0.35],
  [0.26, 0.13]
];
function resolveHudVisualState(bots, sessions, idleColor = "#38bdf8") {
  const alertCount = bots.filter((b) => b.state === "needs_input" || b.state === "error").length + sessions.filter((s) => s.state === "waiting_input" || s.state === "failed").length;
  const activeTasks = sessions.filter(
    (s) => s.kind !== "chat" && (s.state === "queued" || s.state === "thinking" || s.state === "acting" || s.state === "waiting_input")
  ).length;
  const hasError = bots.some((b) => b.state === "error") || sessions.some((s) => s.state === "failed");
  const needsInput = bots.some((b) => b.state === "needs_input") || sessions.some((s) => s.state === "waiting_input");
  const isWorking = bots.some((b) => b.state === "working") || activeTasks > 0;
  let status = "idle";
  let eyeColor = idleColor;
  let pulse = false;
  if (hasError) {
    status = "error";
    eyeColor = "#f05a5a";
    pulse = true;
  } else if (needsInput) {
    status = "needs_input";
    eyeColor = "#f05a5a";
    pulse = true;
  } else if (isWorking) {
    status = "working";
    eyeColor = "#f5a623";
    pulse = true;
  }
  return { status, eyeColor, pulse, alertCount, activeTasks };
}
var IRON_HUD_PLUGIN_ID = "bundled.skin-iron-hud";
var CLASSIC_DASHBOARD_SKIN_ID = "bundled.skin-classic-dashboard";
function parseEyeColor(raw) {
  if (typeof raw !== "string") return null;
  const v = raw.trim();
  return /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(v) ? v : null;
}
function rectToHitPolygon(rect, width, height) {
  const clamp = (v) => Math.min(1, Math.max(0, v));
  const w = Math.max(1, width);
  const h = Math.max(1, height);
  const l = clamp(rect.left / w);
  const r = clamp(rect.right / w);
  const t = clamp(rect.top / h);
  const b = clamp(rect.bottom / h);
  return [
    [l, t],
    [r, t],
    [r, b],
    [l, b]
  ];
}
function createHelmetSvg() {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 220 260");
  svg.setAttribute("class", "hud-helmet-svg");
  const shell = document.createElementNS(ns, "path");
  shell.setAttribute(
    "d",
    "M110 14 L162 34 L184 92 L176 156 L190 176 L160 226 L132 246 L88 246 L60 226 L30 176 L44 156 L36 92 L58 34 Z"
  );
  shell.setAttribute("fill", "#7f1d1d");
  shell.setAttribute("stroke", "#eab308");
  shell.setAttribute("stroke-width", "4");
  const plate = document.createElementNS(ns, "path");
  plate.setAttribute(
    "d",
    "M72 52 L148 52 L156 122 L142 198 L124 222 L96 222 L78 198 L64 122 Z"
  );
  plate.setAttribute("fill", "#eab308");
  plate.setAttribute("opacity", "0.9");
  const eyeLeft = document.createElementNS(ns, "polygon");
  eyeLeft.setAttribute("id", "eye-left");
  eyeLeft.setAttribute("points", "70,108 102,114 96,126 74,122");
  const eyeRight = document.createElementNS(ns, "polygon");
  eyeRight.setAttribute("id", "eye-right");
  eyeRight.setAttribute("points", "150,108 118,114 124,126 146,122");
  const core = document.createElementNS(ns, "circle");
  core.setAttribute("id", "arc-core");
  core.setAttribute("cx", "110");
  core.setAttribute("cy", "74");
  core.setAttribute("r", "6");
  svg.append(shell, plate, eyeLeft, eyeRight, core);
  return svg;
}
function mountIronHud(container, opts) {
  const sdk = opts?.sdk ?? createSkinSdk();
  const { store, client, drawer } = sdk;
  let idleColor = "#38bdf8";
  let popoverOpen = true;
  let rafId = null;
  let animationPaused = false;
  let currentVisual = resolveHudVisualState([], [], idleColor);
  const root = document.createElement("div");
  root.className = "hud-root";
  const helmetBtn = document.createElement("button");
  helmetBtn.type = "button";
  helmetBtn.className = "hud-helmet-btn";
  helmetBtn.dataset.action = "toggle-hud-menu";
  helmetBtn.setAttribute("aria-label", "Iron HUD");
  helmetBtn.setAttribute("aria-expanded", "true");
  const svg = createHelmetSvg();
  const eyeLeft = svg.querySelector("#eye-left");
  const eyeRight = svg.querySelector("#eye-right");
  const arcCore = svg.querySelector("#arc-core");
  helmetBtn.appendChild(svg);
  const alertPill = document.createElement("span");
  alertPill.className = "hud-alert-pill";
  alertPill.dataset.testid = "hud-alert-pill";
  alertPill.style.display = "none";
  helmetBtn.appendChild(alertPill);
  const popover = document.createElement("div");
  popover.className = "hud-popover";
  popover.dataset.testid = "hud-popover";
  const addAction = (label, action, fn, title) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "hud-action-btn";
    btn.textContent = label;
    btn.dataset.action = action;
    if (title) btn.title = title;
    btn.addEventListener("click", fn);
    popover.appendChild(btn);
    return btn;
  };
  const dragHandle = document.createElement("div");
  dragHandle.className = "hud-drag-handle";
  dragHandle.dataset.action = "drag-hud";
  dragHandle.title = "Drag to move the HUD";
  dragHandle.setAttribute("aria-hidden", "true");
  dragHandle.textContent = "\u283F";
  dragHandle.addEventListener("mousedown", (ev) => {
    if (ev.button !== 0) return;
    ev.preventDefault();
    void client.skin_window_start_drag().catch(() => {
    });
  });
  popover.appendChild(dragHandle);
  addAction("Chat", "open-chat", () => {
    const botId = store.getBots()[0]?.id ?? "bot_main";
    drawer.openBotChat(botId);
  });
  addAction("Workflows", "open-workflows", () => {
    drawer.openWorkflowLauncher(store.getProjects()[0]?.id);
  });
  addAction("Tasks", "open-tasks", () => {
    const task = store.getSessions({ kind: "task" })[0] ?? store.getSessions()[0];
    if (task) drawer.openSessionInspector(task.id);
  });
  addAction(
    "Dashboard",
    "switch-to-dashboard",
    () => {
      void client.skin_activate({ skin_id: CLASSIC_DASHBOARD_SKIN_ID }).catch(() => {
      });
    },
    "Switch to the Classic Dashboard skin (all skins: tray menu \u2192 Switch Skin, or \u2318\u21E7Space)"
  );
  addAction(
    "\u2699",
    "open-hud-settings",
    () => {
      const form = drawer.openPluginSettings(IRON_HUD_PLUGIN_ID, "Iron HUD settings");
      form.addEventListener("bs-settings-saved", (ev) => {
        const values = ev.detail?.values;
        applyIdleColor(values?.eye_idle_color);
      });
    },
    "Iron HUD settings"
  ).setAttribute("aria-label", "Iron HUD settings");
  addAction(
    "\u2715",
    "hide-hud",
    () => {
      void client.skin_window_hide().catch(() => {
      });
    },
    "Hide the HUD (bring it back from the tray: Show Bot Swarm)"
  ).setAttribute("aria-label", "Hide the HUD");
  const drawerHost = drawer.host instanceof BsDrawerHost ? drawer.host : new BsDrawerHost();
  drawerHost.store = store;
  drawerHost.client = client;
  helmetBtn.addEventListener("click", () => {
    popoverOpen = !popoverOpen;
    popover.style.display = popoverOpen ? "flex" : "none";
    helmetBtn.setAttribute("aria-expanded", String(popoverOpen));
    publishHitRegions();
  });
  root.append(helmetBtn, popover, drawerHost);
  container.replaceChildren(root);
  const applyVisual = () => {
    currentVisual = resolveHudVisualState(
      store.getBots(),
      store.getSessions(),
      idleColor
    );
    eyeLeft?.setAttribute("fill", currentVisual.eyeColor);
    eyeRight?.setAttribute("fill", currentVisual.eyeColor);
    arcCore?.setAttribute("fill", currentVisual.eyeColor);
    root.dataset.hudStatus = currentVisual.status;
    if (currentVisual.alertCount > 0) {
      alertPill.style.display = "inline-flex";
      alertPill.textContent = String(currentVisual.alertCount);
    } else {
      alertPill.style.display = "none";
      alertPill.textContent = "0";
    }
  };
  const stopRaf = () => {
    if (rafId !== null && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
  };
  const motionQuery = typeof window !== "undefined" && typeof window.matchMedia === "function" ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const syncPowerThrottle = () => {
    const fps = store.getPowerThrottle().target_fps;
    if (fps <= 0 || motionQuery?.matches) {
      animationPaused = true;
      stopRaf();
      eyeLeft?.setAttribute("opacity", "1");
      eyeRight?.setAttribute("opacity", "1");
      return;
    }
    animationPaused = false;
    if (rafId === null && typeof requestAnimationFrame === "function") {
      let lastTick = 0;
      const step = (ts) => {
        if (animationPaused) return;
        const interval = 1e3 / Math.max(1, store.getPowerThrottle().target_fps);
        if (ts - lastTick >= interval) {
          lastTick = ts;
          const opacity = currentVisual.pulse ? String(0.65 + 0.35 * Math.abs(Math.sin(ts / 320))) : "1";
          eyeLeft?.setAttribute("opacity", opacity);
          eyeRight?.setAttribute("opacity", opacity);
        }
        rafId = requestAnimationFrame(step);
      };
      rafId = requestAnimationFrame(step);
    }
  };
  function applyIdleColor(raw) {
    const parsed = parseEyeColor(raw);
    if (!parsed) return;
    idleColor = parsed;
    applyVisual();
  }
  function publishHitRegions() {
    const w = window.innerWidth || 1;
    const h = window.innerHeight || 1;
    const polygons = [HELMET_HIT_POLYGON];
    if (drawerHost.state.open) {
      polygons.push(rectToHitPolygon({ left: 0, top: 0, right: w, bottom: h }, w, h));
    } else if (popoverOpen) {
      const r = popover.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) polygons.push(rectToHitPolygon(r, w, h));
    }
    void client.skin_set_hit_regions({ polygons }).catch(() => {
    });
  }
  const onMotionChange = () => syncPowerThrottle();
  motionQuery?.addEventListener?.("change", onMotionChange);
  const onResize = () => publishHitRegions();
  window.addEventListener("resize", onResize);
  drawerHost.addEventListener("bs-drawer-open", onResize);
  drawerHost.addEventListener("bs-drawer-close", onResize);
  publishHitRegions();
  void client.plugin_get_settings({ plugin_id: IRON_HUD_PLUGIN_ID }).then((payload) => applyIdleColor(payload?.values?.eye_idle_color)).catch(() => {
  });
  const unsub = store.subscribe(() => {
    applyVisual();
    syncPowerThrottle();
  });
  applyVisual();
  syncPowerThrottle();
  if (opts?.autoConnect !== false) {
    void store.connect();
  }
  return {
    sdk,
    isAnimationPaused: () => animationPaused,
    getVisualState: () => currentVisual,
    destroy: () => {
      stopRaf();
      unsub();
      window.removeEventListener("resize", onResize);
      motionQuery?.removeEventListener?.("change", onMotionChange);
      drawerHost.removeEventListener("bs-drawer-open", onResize);
      drawerHost.removeEventListener("bs-drawer-close", onResize);
    }
  };
}
if (typeof document !== "undefined") {
  const app = document.getElementById("app");
  if (app) {
    mountIronHud(app);
  }
}
export {
  HELMET_HIT_POLYGON,
  IRON_HUD_PLUGIN_ID,
  mountIronHud,
  parseEyeColor,
  rectToHitPolygon,
  resolveHudVisualState
};
