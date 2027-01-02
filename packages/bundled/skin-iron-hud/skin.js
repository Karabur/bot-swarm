// skin.tsx
import { mountSkin } from "skin://sdk/index.js";

// IronHud.tsx
import { useEffect, useRef, useState } from "skin://sdk/react.js";
import {
  ApprovalBadge,
  useDrawer,
  useLoad,
  usePrefersReducedMotion,
  useSkinClient,
  useStoredState,
  useWorld
} from "skin://sdk/index.js";

// visual-state.ts
var DEFAULT_IDLE_EYE_COLOR = "#38bdf8";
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
var FULL_WINDOW_POLYGON = [
  [0, 0],
  [1, 0],
  [1, 1],
  [0, 1]
];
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
function resolveHudVisualState(bots, sessions, idleColor = DEFAULT_IDLE_EYE_COLOR) {
  const alertCount = bots.filter((b) => b.state === "needs_input" || b.state === "error").length + sessions.filter((s) => s.state === "waiting_input" || s.state === "failed").length;
  const hasActiveTask = sessions.some(
    (s) => s.kind !== "chat" && (s.state === "queued" || s.state === "thinking" || s.state === "acting" || s.state === "waiting_input")
  );
  const hasError = bots.some((b) => b.state === "error") || sessions.some((s) => s.state === "failed");
  const needsInput = bots.some((b) => b.state === "needs_input") || sessions.some((s) => s.state === "waiting_input");
  const isWorking = bots.some((b) => b.state === "working") || hasActiveTask;
  if (hasError) return { status: "error", eyeColor: "#f05a5a", pulse: true, alertCount };
  if (needsInput) return { status: "needs_input", eyeColor: "#f05a5a", pulse: true, alertCount };
  if (isWorking) return { status: "working", eyeColor: "#f5a623", pulse: true, alertCount };
  return { status: "idle", eyeColor: idleColor, pulse: false, alertCount };
}
function parseEyeColor(raw) {
  if (typeof raw !== "string") return null;
  const v = raw.trim();
  return /^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/.test(v) ? v : null;
}

// IronHud.tsx
import { jsx, jsxs } from "skin://sdk/jsx-runtime.js";
var IRON_HUD_PLUGIN_ID = "bundled.skin-iron-hud";
var CLASSIC_DASHBOARD_SKIN_ID = "bundled.skin-classic-dashboard";
function IronHud() {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const reducedMotion = usePrefersReducedMotion();
  const settings = useLoad(
    () => client.plugin_get_settings({ plugin_id: IRON_HUD_PLUGIN_ID }),
    [client]
  );
  const [savedColor, setSavedColor] = useState(null);
  const [toolbarOpen, setToolbarOpen] = useStoredState("bs-iron-hud-toolbar", true);
  const eyeLeftRef = useRef(null);
  const eyeRightRef = useRef(null);
  const toolbarRef = useRef(null);
  const idleColor = savedColor ?? parseEyeColor(settings.data?.values.eye_idle_color) ?? DEFAULT_IDLE_EYE_COLOR;
  const visual = resolveHudVisualState(world.getBots(), world.getSessions(), idleColor);
  const targetFps = world.getPowerThrottle().target_fps;
  const animationPaused = targetFps <= 0 || reducedMotion;
  const drawerOpen = drawer.current !== null;
  useEffect(() => {
    const setOpacity = (opacity) => {
      eyeLeftRef.current?.setAttribute("opacity", String(opacity));
      eyeRightRef.current?.setAttribute("opacity", String(opacity));
    };
    if (animationPaused || !visual.pulse) {
      setOpacity(1);
      return;
    }
    const interval = 1e3 / Math.max(1, targetFps);
    let lastTick = 0;
    let frame = requestAnimationFrame(function step(ts) {
      if (ts - lastTick >= interval) {
        lastTick = ts;
        setOpacity(0.65 + 0.35 * Math.abs(Math.sin(ts / 320)));
      }
      frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  }, [animationPaused, visual.pulse, targetFps]);
  useEffect(() => {
    const publish = () => {
      const w = window.innerWidth || 1;
      const h = window.innerHeight || 1;
      const polygons = [HELMET_HIT_POLYGON];
      if (drawerOpen) {
        polygons.push(FULL_WINDOW_POLYGON);
      } else if (toolbarOpen) {
        const rect = toolbarRef.current?.getBoundingClientRect();
        if (rect && rect.width > 0 && rect.height > 0) polygons.push(rectToHitPolygon(rect, w, h));
      }
      void client.skin_set_hit_regions({ polygons }).catch(() => {
      });
    };
    publish();
    window.addEventListener("resize", publish);
    return () => window.removeEventListener("resize", publish);
  }, [client, toolbarOpen, drawerOpen]);
  const applySettings = (values) => {
    const color = parseEyeColor(values.eye_idle_color);
    if (color) setSavedColor(color);
  };
  const openTasks = () => {
    const task = world.getSessions({ kind: "task" }).at(0) ?? world.getSessions().at(0);
    if (task) drawer.open({ kind: "session_inspector", sessionId: task.id });
  };
  const chatBotId = world.getLeadBot()?.id ?? "bot_main";
  const actions = [
    {
      label: "Chat",
      action: "open-chat",
      onClick: () => drawer.open({ kind: "bot_chat", botId: chatBotId })
    },
    {
      label: "Workflows",
      action: "open-workflows",
      onClick: () => drawer.open({ kind: "workflow_launcher", projectId: world.getProjects().at(0)?.id })
    },
    { label: "Tasks", action: "open-tasks", onClick: openTasks },
    {
      label: "Dashboard",
      action: "switch-to-dashboard",
      title: "Switch to the Classic Dashboard skin (all skins: tray menu \u2192 Switch Skin, or \u2318\u21E7Space)",
      onClick: () => void client.skin_activate({ skin_id: CLASSIC_DASHBOARD_SKIN_ID }).catch(() => {
      })
    },
    {
      label: "\u2699",
      action: "open-hud-settings",
      title: "Iron HUD settings",
      ariaLabel: "Iron HUD settings",
      onClick: () => drawer.open({
        kind: "plugin_settings",
        pluginId: IRON_HUD_PLUGIN_ID,
        title: "Iron HUD settings",
        onSaved: applySettings
      })
    },
    {
      label: "\u2715",
      action: "hide-hud",
      title: "Hide the HUD (bring it back from the tray: Show Bot Swarm)",
      ariaLabel: "Hide the HUD",
      onClick: () => void client.skin_window_hide().catch(() => {
      })
    }
  ];
  return /* @__PURE__ */ jsxs(
    "div",
    {
      className: "hud-root",
      "data-hud-status": visual.status,
      "data-animation": animationPaused ? "paused" : "running",
      children: [
        /* @__PURE__ */ jsxs(
          "button",
          {
            type: "button",
            className: "hud-helmet-btn",
            "data-action": "toggle-hud-menu",
            "aria-label": "Iron HUD",
            "aria-expanded": toolbarOpen,
            onClick: () => setToolbarOpen(!toolbarOpen),
            children: [
              /* @__PURE__ */ jsxs("svg", { viewBox: "0 0 220 260", className: "hud-helmet-svg", children: [
                /* @__PURE__ */ jsx(
                  "path",
                  {
                    d: "M110 14 L162 34 L184 92 L176 156 L190 176 L160 226 L132 246 L88 246 L60 226 L30 176 L44 156 L36 92 L58 34 Z",
                    fill: "#7f1d1d",
                    stroke: "#eab308",
                    strokeWidth: "4"
                  }
                ),
                /* @__PURE__ */ jsx(
                  "path",
                  {
                    d: "M72 52 L148 52 L156 122 L142 198 L124 222 L96 222 L78 198 L64 122 Z",
                    fill: "#eab308",
                    opacity: "0.9"
                  }
                ),
                /* @__PURE__ */ jsx(
                  "polygon",
                  {
                    ref: eyeLeftRef,
                    id: "eye-left",
                    points: "70,108 102,114 96,126 74,122",
                    fill: visual.eyeColor
                  }
                ),
                /* @__PURE__ */ jsx(
                  "polygon",
                  {
                    ref: eyeRightRef,
                    id: "eye-right",
                    points: "150,108 118,114 124,126 146,122",
                    fill: visual.eyeColor
                  }
                ),
                /* @__PURE__ */ jsx("circle", { id: "arc-core", cx: "110", cy: "74", r: "6", fill: visual.eyeColor })
              ] }),
              visual.alertCount > 0 && /* @__PURE__ */ jsx("span", { className: "hud-alert-pill", "data-testid": "hud-alert-pill", children: visual.alertCount })
            ]
          }
        ),
        toolbarOpen && /* @__PURE__ */ jsxs("div", { ref: toolbarRef, className: "hud-popover", "data-testid": "hud-popover", children: [
          /* @__PURE__ */ jsx(
            "div",
            {
              className: "hud-drag-handle",
              "data-action": "drag-hud",
              title: "Drag to move the HUD",
              "aria-hidden": "true",
              onMouseDown: (ev) => {
                if (ev.button !== 0) return;
                ev.preventDefault();
                void client.skin_window_start_drag().catch(() => {
                });
              },
              children: "\u283F"
            }
          ),
          actions.map((item) => /* @__PURE__ */ jsxs(
            "button",
            {
              type: "button",
              className: "hud-action-btn",
              "data-action": item.action,
              title: item.title,
              "aria-label": item.ariaLabel,
              onClick: item.onClick,
              children: [
                item.label,
                item.action === "open-chat" && /* @__PURE__ */ jsx(ApprovalBadge, { bot_id: chatBotId })
              ]
            },
            item.action
          ))
        ] })
      ]
    }
  );
}

// skin.tsx
import { jsx as jsx2 } from "skin://sdk/jsx-runtime.js";
var app = document.getElementById("app");
if (app) mountSkin(app, /* @__PURE__ */ jsx2(IronHud, {}));
