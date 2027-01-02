import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ApprovalBadge,
  useDrawer,
  useLoad,
  usePrefersReducedMotion,
  useSkinClient,
  useStoredState,
  useWorld,
} from "@bot-swarm/skin-sdk";
import {
  DEFAULT_IDLE_EYE_COLOR,
  FULL_WINDOW_POLYGON,
  HELMET_HIT_POLYGON,
  parseEyeColor,
  rectToHitPolygon,
  resolveHudVisualState,
  type HitPolygon,
} from "./visual-state.js";

const IRON_HUD_PLUGIN_ID = "bundled.skin-iron-hud";
const CLASSIC_DASHBOARD_SKIN_ID = "bundled.skin-classic-dashboard";

/**
 * The floating Iron HUD skin: a helmet in a frameless, transparent window. The color of its
 * eyes shows the state of all Bots; a click on the helmet shows or hides a small toolbar.
 * Clicks outside the helmet and the toolbar go through to the window below.
 */
export function IronHud(): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();
  const reducedMotion = usePrefersReducedMotion();

  const settings = useLoad(
    () => client.plugin_get_settings({ plugin_id: IRON_HUD_PLUGIN_ID }),
    [client],
  );
  const [savedColor, setSavedColor] = useState<string | null>(null);
  const [toolbarOpen, setToolbarOpen] = useStoredState("bs-iron-hud-toolbar", true);

  const eyeLeftRef = useRef<SVGPolygonElement>(null);
  const eyeRightRef = useRef<SVGPolygonElement>(null);
  const toolbarRef = useRef<HTMLDivElement>(null);

  const idleColor =
    savedColor ?? parseEyeColor(settings.data?.values.eye_idle_color) ?? DEFAULT_IDLE_EYE_COLOR;
  const visual = resolveHudVisualState(world.getBots(), world.getSessions(), idleColor);
  const targetFps = world.getPowerThrottle().target_fps;
  const animationPaused = targetFps <= 0 || reducedMotion;
  const drawerOpen = drawer.current !== null;

  // Pulse the eyes directly via SVG attributes when active and motion is allowed.
  useEffect(() => {
    const setOpacity = (opacity: number): void => {
      eyeLeftRef.current?.setAttribute("opacity", String(opacity));
      eyeRightRef.current?.setAttribute("opacity", String(opacity));
    };
    if (animationPaused || !visual.pulse) {
      setOpacity(1);
      return;
    }
    const interval = 1000 / Math.max(1, targetFps);
    let lastTick = 0;
    let frame = requestAnimationFrame(function step(ts: number): void {
      if (ts - lastTick >= interval) {
        lastTick = ts;
        setOpacity(0.65 + 0.35 * Math.abs(Math.sin(ts / 320)));
      }
      frame = requestAnimationFrame(step);
    });
    return () => cancelAnimationFrame(frame);
  }, [animationPaused, visual.pulse, targetFps]);

  // Publish click-through hit polygons whenever toolbar/drawer state or window size changes.
  useEffect(() => {
    const publish = (): void => {
      const w = window.innerWidth || 1;
      const h = window.innerHeight || 1;
      const polygons: HitPolygon[] = [HELMET_HIT_POLYGON];
      if (drawerOpen) {
        polygons.push(FULL_WINDOW_POLYGON);
      } else if (toolbarOpen) {
        const rect = toolbarRef.current?.getBoundingClientRect();
        if (rect && rect.width > 0 && rect.height > 0) polygons.push(rectToHitPolygon(rect, w, h));
      }
      void client.skin_set_hit_regions({ polygons }).catch(() => {});
    };
    publish();
    window.addEventListener("resize", publish);
    return () => window.removeEventListener("resize", publish);
  }, [client, toolbarOpen, drawerOpen]);

  const applySettings = (values: Record<string, unknown>): void => {
    const color = parseEyeColor(values.eye_idle_color);
    if (color) setSavedColor(color);
  };

  const openTasks = (): void => {
    const task = world.getSessions({ kind: "task" }).at(0) ?? world.getSessions().at(0);
    if (task) drawer.open({ kind: "session_inspector", sessionId: task.id });
  };

  const chatBotId = world.getLeadBot()?.id ?? "bot_main";
  const actions: Array<{
    label: string;
    action: string;
    title?: string;
    ariaLabel?: string;
    onClick: () => void;
  }> = [
    {
      label: "Chat",
      action: "open-chat",
      onClick: () =>
        drawer.open({ kind: "bot_chat", botId: chatBotId }),
    },
    {
      label: "Workflows",
      action: "open-workflows",
      onClick: () =>
        drawer.open({ kind: "workflow_launcher", projectId: world.getProjects().at(0)?.id }),
    },
    { label: "Tasks", action: "open-tasks", onClick: openTasks },
    {
      label: "Dashboard",
      action: "switch-to-dashboard",
      title: "Switch to the Classic Dashboard skin (all skins: tray menu → Switch Skin, or ⌘⇧Space)",
      onClick: () =>
        void client.skin_activate({ skin_id: CLASSIC_DASHBOARD_SKIN_ID }).catch(() => {}),
    },
    {
      label: "⚙",
      action: "open-hud-settings",
      title: "Iron HUD settings",
      ariaLabel: "Iron HUD settings",
      onClick: () =>
        drawer.open({
          kind: "plugin_settings",
          pluginId: IRON_HUD_PLUGIN_ID,
          title: "Iron HUD settings",
          onSaved: applySettings,
        }),
    },
    {
      label: "✕",
      action: "hide-hud",
      title: "Hide the HUD (bring it back from the tray: Show Bot Swarm)",
      ariaLabel: "Hide the HUD",
      onClick: () => void client.skin_window_hide().catch(() => {}),
    },
  ];

  return (
    <div
      className="hud-root"
      data-hud-status={visual.status}
      data-animation={animationPaused ? "paused" : "running"}
    >
      <button
        type="button"
        className="hud-helmet-btn"
        data-action="toggle-hud-menu"
        aria-label="Iron HUD"
        aria-expanded={toolbarOpen}
        onClick={() => setToolbarOpen(!toolbarOpen)}
      >
        <svg viewBox="0 0 220 260" className="hud-helmet-svg">
          <path
            d="M110 14 L162 34 L184 92 L176 156 L190 176 L160 226 L132 246 L88 246 L60 226 L30 176 L44 156 L36 92 L58 34 Z"
            fill="#7f1d1d"
            stroke="#eab308"
            strokeWidth="4"
          />
          <path
            d="M72 52 L148 52 L156 122 L142 198 L124 222 L96 222 L78 198 L64 122 Z"
            fill="#eab308"
            opacity="0.9"
          />
          <polygon
            ref={eyeLeftRef}
            id="eye-left"
            points="70,108 102,114 96,126 74,122"
            fill={visual.eyeColor}
          />
          <polygon
            ref={eyeRightRef}
            id="eye-right"
            points="150,108 118,114 124,126 146,122"
            fill={visual.eyeColor}
          />
          <circle id="arc-core" cx="110" cy="74" r="6" fill={visual.eyeColor} />
        </svg>
        {visual.alertCount > 0 && (
          <span className="hud-alert-pill" data-testid="hud-alert-pill">
            {visual.alertCount}
          </span>
        )}
      </button>

      {toolbarOpen && (
        <div ref={toolbarRef} className="hud-popover" data-testid="hud-popover">
          <div
            className="hud-drag-handle"
            data-action="drag-hud"
            title="Drag to move the HUD"
            aria-hidden="true"
            onMouseDown={(ev) => {
              if (ev.button !== 0) return;
              ev.preventDefault();
              void client.skin_window_start_drag().catch(() => {});
            }}
          >
            ⠿
          </div>
          {actions.map((item) => (
            <button
              key={item.action}
              type="button"
              className="hud-action-btn"
              data-action={item.action}
              title={item.title}
              aria-label={item.ariaLabel}
              onClick={item.onClick}
            >
              {item.label}
              {item.action === "open-chat" && <ApprovalBadge bot_id={chatBotId} />}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
